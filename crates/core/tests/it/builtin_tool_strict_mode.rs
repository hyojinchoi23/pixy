use std::{fs, sync::Arc};

use parking_lot::Mutex;
use pixy_ai::types::{ConstrainedSampling, ConstrainedSamplingConfig, StrictSampling};
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::ExtensionBindings,
        extensions::SessionStartEvent,
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension,
            ResourceLoaderReloadOptions,
        },
        sdk::{CreateAgentSessionOptions, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, share_session},
        settings_manager::SettingsManager,
        tools::{
            ToolName, ToolsOptions, create_all_tool_definitions, create_coding_tool_definitions,
            create_read_only_tool_definitions, wrap_tool_definition,
        },
    },
};
use serde_json::json;
use tempfile::TempDir;

use crate::session_support::factory;

const STRICT_TOOL_NAMES: [ToolName; 5] = [
    ToolName::Read,
    ToolName::Bash,
    ToolName::Powershell,
    ToolName::Edit,
    ToolName::Write,
];

fn is_strict_prefer(sampling: Option<&ConstrainedSampling>) -> bool {
    matches!(
        sampling,
        Some(ConstrainedSampling::Config(
            ConstrainedSamplingConfig::JsonSchema {
                strict: StrictSampling::Prefer
            }
        ))
    )
}

#[test]
fn prefers_strict_sampling_for_builtin_tools() {
    let definitions = create_all_tool_definitions(&ToolsOptions::default());
    for name in STRICT_TOOL_NAMES {
        let definition = &definitions[&name];
        assert!(
            is_strict_prefer(definition.declaration.constrained_sampling.as_ref()),
            "{name:?}"
        );
        let tool = wrap_tool_definition(definition);
        assert!(
            is_strict_prefer(tool.declaration().constrained_sampling.as_ref()),
            "{name:?}"
        );
    }
    for name in [ToolName::Grep, ToolName::Find, ToolName::Ls] {
        assert!(
            definitions[&name]
                .declaration
                .constrained_sampling
                .is_none(),
            "{name:?}"
        );
    }
    assert_eq!(
        definitions[&ToolName::Read].declaration.parameters["required"],
        json!(["path"])
    );
    assert_eq!(
        definitions[&ToolName::Bash].declaration.parameters["required"],
        json!(["command"])
    );
}

#[test]
fn preserves_explicit_opt_outs_when_wrapping_definitions_for_execution() {
    let definitions = create_all_tool_definitions(&ToolsOptions::default());
    for name in STRICT_TOOL_NAMES {
        let definition = &definitions[&name];
        let mut override_definition = definition.clone();
        Arc::make_mut(&mut override_definition.declaration).constrained_sampling =
            Some(ConstrainedSampling::Flag(false));

        let wrapped = wrap_tool_definition(&override_definition);

        assert!(matches!(
            wrapped.declaration().constrained_sampling,
            Some(ConstrainedSampling::Flag(false))
        ));
        assert!(Arc::ptr_eq(
            &override_definition.execute,
            &definition.execute
        ));
        assert_eq!(
            override_definition.options.prepare_arguments.is_some(),
            definition.options.prepare_arguments.is_some()
        );
        if let (Some(left), Some(right)) = (
            &override_definition.options.prepare_arguments,
            &definition.options.prepare_arguments,
        ) {
            assert!(Arc::ptr_eq(left, right));
        }
        assert_eq!(
            override_definition.options.prompt_guidelines,
            definition.options.prompt_guidelines
        );
        assert!(is_strict_prefer(
            definition.declaration.constrained_sampling.as_ref()
        ));
    }
}

#[test]
fn keeps_builtin_tool_order_and_declarations_stable() {
    let definitions = create_all_tool_definitions(&ToolsOptions::default());

    assert_eq!(
        definitions
            .keys()
            .map(|name| name.as_str())
            .collect::<Vec<_>>(),
        [
            "read",
            "bash",
            "powershell",
            "edit",
            "write",
            "grep",
            "find",
            "ls",
            "webfetch"
        ]
    );
    let wrapped = wrap_tool_definition(&definitions[&ToolName::Edit]);
    assert_eq!(wrapped.label, "edit");
    assert!(wrapped.prepare_arguments.is_some());
}

#[test]
fn keeps_default_builtin_tool_definition_lists_in_order() {
    let options = ToolsOptions::default();
    let names = |definitions: Vec<pixy_core::core::extensions::ToolDefinition>| {
        definitions
            .iter()
            .map(|definition| definition.name().to_owned())
            .collect::<Vec<_>>()
    };

    assert_eq!(
        names(create_coding_tool_definitions(&options)),
        ["read", "bash", "edit", "write", "grep", "find", "webfetch"]
    );
    assert_eq!(
        names(create_read_only_tool_definitions(&options)),
        ["read", "grep", "find", "ls"]
    );
}

#[tokio::test]
async fn allows_extensions_to_re_register_tools_without_strict_sampling() {
    for active_tools in [
        Vec::<&str>::new(),
        vec!["read"],
        vec!["read", "bash", "powershell", "edit", "write"],
    ] {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let cwd = root.join("project");
        let agent_dir = root.join("agent");
        fs::create_dir_all(&cwd).expect("cwd");
        fs::create_dir_all(&agent_dir).expect("agent dir");
        let environment = SessionEnvironment::new(&cwd, &root, |_| None)
            .with_app_config(AppConfig::from_package_json("{}").expect("config"));
        let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
            &environment,
            json!({"defaultTools": active_tools})
                .as_object()
                .expect("settings")
                .clone(),
            Default::default(),
        )));
        let names: Vec<String> = active_tools.iter().map(|name| (*name).to_owned()).collect();
        let extension = InlineExtension::anonymous(factory(move |api| {
            let handle = api.clone();
            let names = names.clone();
            api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
                let definitions = create_all_tool_definitions(&ToolsOptions::default());
                for name in STRICT_TOOL_NAMES {
                    let mut definition = definitions[&name].clone();
                    Arc::make_mut(&mut definition.declaration).constrained_sampling =
                        Some(ConstrainedSampling::Flag(false));
                    handle.register_tool(definition)?;
                }
                handle.set_active_tools(names.clone())?;
                Ok(None)
            })?;
            Ok(())
        }));
        let mut loader = DefaultResourceLoader::new(
            &environment,
            &cwd,
            &agent_dir,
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
            .expect("reload");
        let session = create_agent_session(
            &environment,
            CreateAgentSessionOptions {
                cwd: Some(cwd.clone()),
                agent_dir: Some(agent_dir.clone()),
                settings_manager: Some(settings),
                session_manager: Some(share_session(
                    SessionManager::in_memory(
                        &environment,
                        NewSessionOptions::default(),
                        Vec::new(),
                    )
                    .expect("session manager"),
                )),
                resource_loader: Some(Box::new(loader)),
                ..Default::default()
            },
        )
        .await
        .expect("session")
        .session;
        let original_prompt = session.system_prompt();
        session.bind_extensions(ExtensionBindings::default()).await;
        assert_eq!(session.get_active_tool_names(), active_tools);
        assert_eq!(session.system_prompt(), original_prompt);
        for name in STRICT_TOOL_NAMES {
            let definition = session
                .get_tool_definition(name.as_str())
                .expect("definition");
            assert!(
                matches!(
                    definition.declaration.constrained_sampling,
                    Some(ConstrainedSampling::Flag(false))
                ),
                "{name:?}"
            );
        }
        for tool in session.agent().state().tools {
            assert!(
                matches!(
                    tool.declaration().constrained_sampling,
                    Some(ConstrainedSampling::Flag(false))
                ),
                "{}",
                tool.declaration().name
            );
        }
        session.dispose();
    }
}
