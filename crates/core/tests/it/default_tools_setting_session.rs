use std::{fs, path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::{AgentSession, NavigateTreeOptions, ReloadOptions},
        extensions::{SessionStartEvent, ToolDefinition},
        messages::AgentMessage as CoreMessage,
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension,
            ResourceLoaderReloadOptions,
        },
        sdk::{CreateAgentSessionOptions, NoTools, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{
            NewSessionOptions, SessionManager, SharedSession, SummaryMetadata, share_session,
        },
        settings_manager::SettingsManager,
    },
    extensions::codemode::create_codemode_extension,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::session_support::{factory, text_result, text_tool};

struct Setup {
    _temp: TempDir,
    cwd: PathBuf,
    agent_dir: PathBuf,
    environment: SessionEnvironment,
}

#[derive(Default)]
struct ToolOptions {
    tools: Option<Vec<String>>,
    exclude_tools: Option<Vec<String>>,
    no_tools: Option<NoTools>,
    custom_tools: Vec<ToolDefinition>,
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn setup() -> Setup {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let cwd = root.join("project");
    let agent_dir = root.join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    let environment = SessionEnvironment::new(&cwd, &root, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
    Setup {
        _temp: temp,
        cwd,
        agent_dir,
        environment,
    }
}

fn extension_tool(name: &str, default_active: Option<bool>) -> ToolDefinition {
    let mut definition = text_tool(name, |_args| Box::pin(async { Ok(text_result("ok")) }));
    definition.options.default_active = default_active;
    definition
}

fn extension_tools(inactive_only: bool) -> InlineExtension {
    InlineExtension::anonymous(factory(move |api| {
        api.register_tool(extension_tool("inactive_tool", Some(false)))?;
        if !inactive_only {
            api.register_tool(extension_tool("active_tool", None))?;
        }
        Ok(())
    }))
}

async fn session_with(
    setup: &Setup,
    settings: Arc<Mutex<SettingsManager>>,
    session_manager: SharedSession,
    extension: InlineExtension,
    options: ToolOptions,
) -> AgentSession {
    let mut loader = DefaultResourceLoader::new(
        &setup.environment,
        &setup.cwd,
        &setup.agent_dir,
        settings.clone(),
        DefaultResourceLoaderOptions {
            extension_factories: vec![extension],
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
    create_agent_session(
        &setup.environment,
        CreateAgentSessionOptions {
            cwd: Some(setup.cwd.clone()),
            agent_dir: Some(setup.agent_dir.clone()),
            settings_manager: Some(settings),
            session_manager: Some(session_manager),
            resource_loader: Some(Box::new(loader)),
            tools: options.tools,
            exclude_tools: options.exclude_tools,
            no_tools: options.no_tools,
            custom_tools: options.custom_tools,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .session
}

fn write_settings(setup: &Setup, settings: Value) {
    fs::write(setup.agent_dir.join("settings.json"), settings.to_string()).unwrap();
}

async fn file_session(setup: &Setup, options: ToolOptions) -> AgentSession {
    file_session_with(setup, options, extension_tools(true)).await
}

async fn file_session_with(
    setup: &Setup,
    options: ToolOptions,
    extension: InlineExtension,
) -> AgentSession {
    let settings = Arc::new(Mutex::new(
        SettingsManager::create(
            &setup.environment,
            Some(&setup.agent_dir),
            Default::default(),
        )
        .unwrap(),
    ));
    let manager = share_session(
        SessionManager::in_memory(&setup.environment, NewSessionOptions::default(), Vec::new())
            .unwrap(),
    );
    session_with(setup, settings, manager, extension, options).await
}

fn sorted(names: Vec<String>) -> Vec<String> {
    let mut names = names;
    names.sort();
    names
}

async fn assert_mode_reload_matches_fresh(from: &str, to: &str, expected: &[&str]) {
    let setup = setup();
    let codemode =
        || InlineExtension::anonymous(factory(create_codemode_extension(Default::default())));
    write_settings(&setup, json!({"toolMode": from}));
    let session = file_session_with(&setup, ToolOptions::default(), codemode()).await;
    write_settings(&setup, json!({"toolMode": to}));
    session.reload(ReloadOptions::default()).await.unwrap();
    let fresh = file_session_with(&setup, ToolOptions::default(), codemode()).await;
    assert_eq!(sorted(fresh.get_active_tool_names()), strings(expected));
    assert_eq!(
        sorted(session.get_active_tool_names()),
        sorted(fresh.get_active_tool_names())
    );
    session.dispose();
    fresh.dispose();
}

#[tokio::test]
async fn reloads_codemode_to_the_fresh_direct_tool_set() {
    assert_mode_reload_matches_fresh("codemode", "direct", &["bash", "edit", "read", "write"])
        .await;
}

#[tokio::test]
async fn reloads_direct_to_the_fresh_codemode_tool_set() {
    assert_mode_reload_matches_fresh(
        "direct",
        "codemode",
        &[
            "bash", "codemode", "edit", "find", "grep", "read", "webfetch", "write",
        ],
    )
    .await;
}

#[tokio::test]
async fn keeps_explicit_and_extension_activated_tools_across_mode_reload() {
    let setup = setup();
    write_settings(
        &setup,
        json!({"toolMode": "codemode", "defaultTools": ["+grep", "-codemode"]}),
    );
    let extension = InlineExtension::anonymous(factory(|api| {
        api.register_tool(extension_tool("codemode", Some(false)))?;
        let api = api.clone();
        let handle = api.clone();
        api.on_sync::<SessionStartEvent>(move |event, _| {
            if event.reason == pixy_core::core::extensions::SessionStartReason::Startup {
                let mut active = handle.get_active_tools()?;
                active.push("codemode".into());
                handle.set_active_tools(active)?;
            }
            Ok(None)
        })?;
        Ok(())
    }));
    let session = file_session_with(
        &setup,
        ToolOptions {
            tools: Some(strings(&["+find"])),
            ..Default::default()
        },
        extension,
    )
    .await;
    session.bind_extensions(Default::default()).await;
    write_settings(&setup, json!({"toolMode": "direct"}));
    session.reload(ReloadOptions::default()).await.unwrap();
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["bash", "codemode", "edit", "find", "grep", "read", "write"])
    );
    session.dispose();
}

#[tokio::test]
async fn activates_only_tools_newly_added_to_default_tools() {
    let setup = setup();
    write_settings(&setup, json!({"toolMode": "codemode"}));
    let session = file_session(&setup, ToolOptions::default()).await;
    assert_eq!(
        session.get_active_tool_names(),
        strings(&["read", "bash", "edit", "write", "grep", "find", "webfetch"])
    );
    session.set_active_tools_by_name(&strings(&[
        "read", "edit", "write", "grep", "find", "webfetch",
    ]));

    write_settings(
        &setup,
        json!({"toolMode": "codemode", "defaultTools": ["+inactive_tool", "+ls"]}),
    );
    session.reload(ReloadOptions::default()).await.unwrap();
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&[
            "edit",
            "find",
            "grep",
            "inactive_tool",
            "ls",
            "read",
            "webfetch",
            "write"
        ])
    );

    write_settings(
        &setup,
        json!({"toolMode": "codemode", "defaultTools": ["-read"]}),
    );
    session.reload(ReloadOptions::default()).await.unwrap();
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&[
            "edit",
            "find",
            "grep",
            "inactive_tool",
            "ls",
            "read",
            "webfetch",
            "write"
        ])
    );
    session.dispose();
}

#[tokio::test]
async fn keeps_tools_removed_by_name_tool_options_removed_on_reload() {
    let setup = setup();
    write_settings(&setup, json!({"defaultTools": ["read"]}));
    let session = file_session(
        &setup,
        ToolOptions {
            tools: Some(strings(&["-bash", "+grep"])),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(session.get_active_tool_names(), strings(&["read", "grep"]));

    write_settings(
        &setup,
        json!({"defaultTools": ["read", "bash", "inactive_tool"]}),
    );
    session.reload(ReloadOptions::default()).await.unwrap();
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["grep", "inactive_tool", "read"])
    );
    session.dispose();
}

#[tokio::test]
async fn keeps_explicit_tool_options_on_reload() {
    let setup = setup();
    let allowlisted = file_session(
        &setup,
        ToolOptions {
            tools: Some(strings(&["read"])),
            ..Default::default()
        },
    )
    .await;
    write_settings(&setup, json!({"defaultTools": ["+grep"]}));
    allowlisted.reload(ReloadOptions::default()).await.unwrap();
    assert_eq!(allowlisted.get_active_tool_names(), strings(&["read"]));
    allowlisted.dispose();

    write_settings(&setup, json!({}));
    let builtinless = file_session(
        &setup,
        ToolOptions {
            no_tools: Some(NoTools::Builtin),
            ..Default::default()
        },
    )
    .await;
    write_settings(&setup, json!({"defaultTools": ["+grep"]}));
    builtinless.reload(ReloadOptions::default()).await.unwrap();
    assert!(builtinless.get_active_tool_names().is_empty());
    builtinless.dispose();

    write_settings(&setup, json!({"toolMode": "codemode"}));
    let excluded = file_session(
        &setup,
        ToolOptions {
            exclude_tools: Some(strings(&["grep"])),
            ..Default::default()
        },
    )
    .await;
    write_settings(
        &setup,
        json!({"toolMode": "codemode", "defaultTools": ["+grep", "+inactive_tool"]}),
    );
    excluded.reload(ReloadOptions::default()).await.unwrap();
    assert_eq!(
        sorted(excluded.get_active_tool_names()),
        strings(&[
            "bash",
            "edit",
            "find",
            "inactive_tool",
            "read",
            "webfetch",
            "write"
        ])
    );
    excluded.dispose();
}

fn tool_references(names: &[&str]) -> Value {
    Value::Array(
        names
            .iter()
            .map(|name| json!({"name": name, "description": name, "parameters": {"type": "object", "properties": {}}}))
            .collect(),
    )
}

fn record_loadout_change(manager: &SharedSession, added: &[&str], removed: &[&str]) -> String {
    let mut message = json!({"role": "system", "content": "", "timestamp": 1});
    if !added.is_empty() {
        message["toolsAdded"] = tool_references(added);
    }
    if !removed.is_empty() {
        message["toolsRemoved"] = tool_references(removed);
    }
    manager
        .lock()
        .append_message(CoreMessage::new(message))
        .unwrap()
}

fn append_user(manager: &SharedSession, text: &str) -> String {
    manager
        .lock()
        .append_message(CoreMessage::new(
            json!({"role": "user", "content": text, "timestamp": 1}),
        ))
        .unwrap()
}

fn new_manager(setup: &Setup) -> SharedSession {
    share_session(
        SessionManager::in_memory(&setup.environment, NewSessionOptions::default(), Vec::new())
            .unwrap(),
    )
}

fn recorded_manager(setup: &Setup, tool_names: &[&str]) -> SharedSession {
    let manager = new_manager(setup);
    record_loadout_change(&manager, tool_names, &[]);
    manager
}

fn changed_manager(setup: &Setup) -> SharedSession {
    let manager = recorded_manager(setup, &["read", "grep", "active_tool"]);
    record_loadout_change(&manager, &["inactive_tool"], &["active_tool"]);
    manager
}

async fn resume(setup: &Setup, manager: SharedSession, options: ToolOptions) -> AgentSession {
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &setup.environment,
        Default::default(),
        Default::default(),
    )));
    session_with(setup, settings, manager, extension_tools(false), options).await
}

#[tokio::test]
async fn restores_the_loadout_the_transcript_records() {
    let setup = setup();
    let session = resume(&setup, changed_manager(&setup), ToolOptions::default()).await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["grep", "inactive_tool", "read"])
    );
    session.dispose();
}

#[tokio::test]
async fn activates_extension_tools_the_transcript_never_added_or_removed() {
    let setup = setup();
    let session = resume(
        &setup,
        recorded_manager(&setup, &["read", "grep"]),
        ToolOptions::default(),
    )
    .await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["active_tool", "grep", "read"])
    );
    session.dispose();
}

#[tokio::test]
async fn keeps_tools_removed_before_a_compaction_inactive() {
    let setup = setup();
    let manager = changed_manager(&setup);
    let kept = append_user(&manager, "hi");
    manager
        .lock()
        .append_compaction("summary", Some(&kept), 1000, SummaryMetadata::default())
        .unwrap();
    let session = resume(&setup, manager, ToolOptions::default()).await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["grep", "inactive_tool", "read"])
    );
    session.dispose();
}

#[tokio::test]
async fn restores_the_target_branchs_loadout_on_tree_navigation() {
    let setup = setup();
    let manager = recorded_manager(&setup, &["read", "grep"]);
    record_loadout_change(&manager, &[], &["grep"]);
    let target = append_user(&manager, "first");
    record_loadout_change(&manager, &["grep"], &["active_tool"]);
    let session = resume(&setup, manager, ToolOptions::default()).await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["grep", "read"])
    );

    session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();

    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["active_tool", "read"])
    );
    session.dispose();
}

#[tokio::test]
async fn keeps_registered_tools_outside_the_tools_allowlist_inactive_on_tree_navigation() {
    let setup = setup();
    let manager = recorded_manager(&setup, &["read"]);
    let target = append_user(&manager, "first");
    let session = resume(
        &setup,
        manager,
        ToolOptions {
            tools: Some(strings(&["read"])),
            custom_tools: vec![extension_tool("mcp__server__lookup", None)],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(session.get_active_tool_names(), strings(&["read"]));

    session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();

    assert_eq!(session.get_active_tool_names(), strings(&["read"]));
    session.dispose();
}

#[tokio::test]
async fn does_not_restore_excluded_tools() {
    let setup = setup();
    let session = resume(
        &setup,
        changed_manager(&setup),
        ToolOptions {
            exclude_tools: Some(strings(&["inactive_tool"])),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["grep", "read"])
    );
    session.dispose();
}

#[tokio::test]
async fn uses_explicit_tool_options_instead_of_the_recorded_loadout() {
    let setup = setup();
    let allowlisted = resume(
        &setup,
        changed_manager(&setup),
        ToolOptions {
            tools: Some(strings(&["read", "write"])),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        allowlisted.get_active_tool_names(),
        strings(&["read", "write"])
    );
    allowlisted.dispose();

    let builtinless = resume(
        &setup,
        changed_manager(&setup),
        ToolOptions {
            no_tools: Some(NoTools::Builtin),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        builtinless.get_active_tool_names(),
        strings(&["active_tool"])
    );
    builtinless.dispose();
}

#[tokio::test]
async fn applies_plus_and_minus_name_tool_options_to_the_recorded_loadout() {
    let setup = setup();
    let session = resume(
        &setup,
        changed_manager(&setup),
        ToolOptions {
            tools: Some(strings(&["-grep", "+write"])),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["inactive_tool", "read", "write"])
    );
    session.dispose();
}

#[tokio::test]
async fn uses_the_default_tools_when_the_transcript_records_no_loadout() {
    let setup = setup();
    let manager = new_manager(&setup);
    append_user(&manager, "hi");
    let session = resume(&setup, manager, ToolOptions::default()).await;
    let tools = sorted(session.get_active_tool_names());
    assert!(
        matches!(tools.as_slice(), [extension, shell]
        if extension == "active_tool" && (shell == "bash" || cfg!(windows) && shell == "powershell")),
        "{tools:?}"
    );
    session.dispose();
}

async fn default_tools_session(
    setup: &Setup,
    default_tools: &[&str],
    options: ToolOptions,
    extension: InlineExtension,
) -> AgentSession {
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &setup.environment,
        json!({"toolMode": "codemode", "defaultTools": default_tools})
            .as_object()
            .unwrap()
            .clone(),
        Default::default(),
    )));
    session_with(setup, settings, new_manager(setup), extension, options).await
}

#[tokio::test]
async fn activates_an_inactive_extension_tool_with_plus_name() {
    let setup = setup();
    let session = default_tools_session(
        &setup,
        &["+inactive_tool", "-write"],
        ToolOptions::default(),
        extension_tools(true),
    )
    .await;

    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&[
            "bash",
            "edit",
            "find",
            "grep",
            "inactive_tool",
            "read",
            "webfetch"
        ])
    );
    session.dispose();
}

#[tokio::test]
async fn keeps_extension_and_sdk_custom_tools_enabled() {
    let setup = setup();
    let extension = InlineExtension::anonymous(factory(|api| {
        api.register_tool(extension_tool("static_tool", None))?;
        let handle = api.clone();
        api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
            handle.register_tool(extension_tool("dynamic_tool", None))?;
            Ok(None)
        })?;
        Ok(())
    }));
    let session = default_tools_session(
        &setup,
        &["grep"],
        ToolOptions {
            custom_tools: vec![extension_tool("sdk_tool", None)],
            ..Default::default()
        },
        extension,
    )
    .await;
    session.bind_extensions(Default::default()).await;

    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&["dynamic_tool", "grep", "sdk_tool", "static_tool"])
    );
    let all: Vec<String> = session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    for name in ["read", "dynamic_tool", "sdk_tool", "static_tool"] {
        assert!(all.contains(&name.to_owned()), "{name} is missing");
    }
    session.dispose();
}

#[tokio::test]
async fn applies_plus_and_minus_name_tool_options_to_the_default_selection() {
    let setup = setup();
    let session = default_tools_session(
        &setup,
        &["+ls"],
        ToolOptions {
            tools: Some(strings(&["+inactive_tool", "-write"])),
            ..Default::default()
        },
        extension_tools(false),
    )
    .await;
    assert_eq!(
        sorted(session.get_active_tool_names()),
        strings(&[
            "active_tool",
            "bash",
            "edit",
            "find",
            "grep",
            "inactive_tool",
            "ls",
            "read",
            "webfetch"
        ])
    );
    session.dispose();

    let tool_less = default_tools_session(
        &setup,
        &["read"],
        ToolOptions {
            no_tools: Some(NoTools::All),
            tools: Some(strings(&["+inactive_tool"])),
            ..Default::default()
        },
        extension_tools(false),
    )
    .await;
    assert_eq!(
        tool_less.get_active_tool_names(),
        strings(&["inactive_tool"])
    );
    tool_less.dispose();
}
