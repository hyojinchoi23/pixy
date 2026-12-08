use std::{path::PathBuf, process::ExitCode, sync::Arc};

use parking_lot::Mutex;

use pixy_core::{
    config::{PackageAssets, PackageLayout, get_home_agent_dir},
    core::{
        agent_session::{PromptResources, ToolPreview, ToolPreviewConfig},
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoader,
            ResourceLoaderReloadOptions,
        },
        sdk::{ToolSelectionOptions, resolve_tool_selection},
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
        system_prompt::{ContextFile, PromptDocsPaths},
        tools::ToolsOptions,
    },
};
use serde_json::{Map, Value, json};

fn run(sandbox: PathBuf, package_dir: PathBuf) -> Result<Value, String> {
    let home = sandbox.join("home");
    let environment = SessionEnvironment::new(&sandbox, &home, |_| None);
    let agent_dir = get_home_agent_dir(&environment);
    let settings = SettingsManager::create(
        &environment,
        Some(&agent_dir),
        SettingsManagerCreateOptions::default(),
    )
    .map_err(|error| error.to_string())?;
    let selection = resolve_tool_selection(&settings, &ToolSelectionOptions::default())
        .map_err(|error| error.to_string())?;
    let settings = Arc::new(Mutex::new(settings));
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &sandbox,
        &agent_dir,
        settings,
        DefaultResourceLoaderOptions::default(),
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?
        .block_on(loader.reload(ResourceLoaderReloadOptions::default()))
        .map_err(|error| error.to_string())?;
    let assets = PackageAssets::new(
        PackageLayout::Executable(&package_dir.join("pixy")),
        &environment,
    )
    .map_err(|error| error.to_string())?;
    let session = ToolPreview::new(ToolPreviewConfig {
        cwd: sandbox.to_string_lossy().into_owned(),
        docs: PromptDocsPaths {
            readme: assets.readme_path().to_string_lossy().into_owned(),
            docs: assets.docs_path().to_string_lossy().into_owned(),
            examples: assets.examples_path().to_string_lossy().into_owned(),
        },
        resources: PromptResources {
            system_prompt: loader.get_system_prompt().map(str::to_owned),
            append_system_prompt: loader.get_append_system_prompt().to_vec(),
            skills: loader.get_skills().skills,
            context_files: loader
                .get_agents_files()
                .iter()
                .map(|file| ContextFile {
                    path: file.path.to_string_lossy().into_owned(),
                    content: file.content.clone(),
                })
                .collect(),
        },
        selection,
        tools_options: ToolsOptions::default(),
        custom_tools: Vec::new(),
        context_factory: std::sync::Arc::new(|_, _| {
            unreachable!("the prompt diff never runs a tool")
        }),
    });
    let tools: Vec<Value> = session
        .active_tools()
        .iter()
        .map(|tool| {
            let declaration = tool.declaration();
            let mut entry = Map::new();
            entry.insert("name".into(), json!(declaration.name));
            entry.insert("label".into(), json!(tool.label));
            entry.insert("description".into(), json!(declaration.description));
            entry.insert("parameters".into(), declaration.parameters.clone());
            if let Some(sampling) = &declaration.constrained_sampling {
                entry.insert("constrainedSampling".into(), json!(sampling));
            }
            if let Some(schema) = &tool.output_schema {
                entry.insert("outputSchema".into(), schema.clone());
            }
            Value::Object(entry)
        })
        .collect();
    Ok(json!({
        "systemPrompt": session.system_prompt(environment.prompt_date()).map_err(|error| error.to_string())?,
        "tools": tools,
    }))
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(sandbox), Some(package_dir)) = (args.next(), args.next()) else {
        eprintln!("usage: diff_system_prompt <sandbox-dir> <package-dir>");
        return ExitCode::from(2);
    };
    match run(sandbox.into(), package_dir.into()) {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
