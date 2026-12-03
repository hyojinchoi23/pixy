use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;

use crate::{
    core::{
        extensions::{ExtensionMode, ProjectTrustContext},
        project_trust::{
            DefaultProjectTrust, ResolveProjectTrustedOptions, resolve_project_trusted,
        },
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, LoadExtensionsResult,
            ProjectTrustResolver, ResourceLoaderReloadOptions,
        },
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
        trust_manager::{ProjectTrustStore, has_trust_requiring_project_resources},
    },
    main::commands::{SharedSettings, saved_trust},
};

pub struct CommandSettings {
    pub settings: SharedSettings,
    pub warnings: Vec<String>,
}

pub struct CommandSettingsOptions<'a> {
    pub environment: &'a SessionEnvironment,
    pub cwd: &'a Path,
    pub agent_dir: &'a Path,
    pub trust_override: Option<bool>,
    pub saved_trust_only: bool,
}

/// The settings a management command runs with. No trust prompt exists, so a project with no
/// stored decision and a default of `ask` stays untrusted, as it does in print mode.
pub async fn create_command_settings(
    options: CommandSettingsOptions<'_>,
) -> Result<CommandSettings, String> {
    let CommandSettingsOptions {
        environment,
        cwd,
        agent_dir,
        trust_override,
        saved_trust_only,
    } = options;
    let manager = SettingsManager::create(
        environment,
        Some(agent_dir),
        SettingsManagerCreateOptions {
            project_trusted: false,
        },
    )
    .map_err(|error| error.to_string())?;
    let default_trust = DefaultProjectTrust::parse(manager.get_default_project_trust())
        .unwrap_or(DefaultProjectTrust::Ask);
    let settings = Arc::new(Mutex::new(manager));
    let store = ProjectTrustStore::new(environment, agent_dir);
    let warnings = Arc::new(Mutex::new(Vec::<String>::new()));
    let trusted = if saved_trust_only {
        trust_override.unwrap_or_else(|| saved_trust(&store, cwd))
    } else if trust_override.is_none() && has_trust_requiring_project_resources(environment, cwd) {
        let decided = Arc::new(Mutex::new(None::<bool>));
        let sink = warnings.clone();
        let result_slot = decided.clone();
        let resolver_environment = environment.clone();
        let resolver_agent_dir = agent_dir.to_owned();
        let resolver_cwd = cwd.to_owned();
        let resolve_project_trust: ProjectTrustResolver =
            Box::new(move |extensions: &LoadExtensionsResult| {
                let runner = extensions.runner.clone();
                for error in &extensions.errors {
                    sink.lock().push(format!(
                        "Failed to load extension \"{}\": {}",
                        error.path.display(),
                        error.error
                    ));
                }
                Box::pin(async move {
                    let store = ProjectTrustStore::new(&resolver_environment, &resolver_agent_dir);
                    let report_sink = sink.clone();
                    let report = move |message: String| report_sink.lock().push(message);
                    let trusted = resolve_project_trusted(ResolveProjectTrustedOptions {
                        environment: &resolver_environment,
                        cwd: resolver_cwd.clone(),
                        trust_store: &store,
                        trust_override: None,
                        default_project_trust: Some(default_trust),
                        runner: Some(&runner),
                        project_trust_context: ProjectTrustContext {
                            cwd: resolver_cwd,
                            mode: ExtensionMode::Print,
                            ui: None,
                        },
                        on_extension_error: Some(&report),
                    })
                    .await
                    .unwrap_or(false);
                    *result_slot.lock() = Some(trusted);
                    trusted
                })
            });
        let mut loader = DefaultResourceLoader::new(
            environment,
            cwd,
            agent_dir,
            settings.clone(),
            DefaultResourceLoaderOptions::default(),
        );
        loader
            .reload(ResourceLoaderReloadOptions {
                resolve_project_trust: Some(resolve_project_trust),
            })
            .await
            .map_err(|error| error.to_string())?;
        let decision = *decided.lock();
        decision.unwrap_or(false)
    } else {
        let sink = warnings.clone();
        let report = move |message: String| sink.lock().push(message);
        resolve_project_trusted(ResolveProjectTrustedOptions {
            environment,
            cwd: PathBuf::from(cwd),
            trust_store: &store,
            trust_override,
            default_project_trust: Some(default_trust),
            runner: None,
            project_trust_context: ProjectTrustContext {
                cwd: cwd.to_owned(),
                mode: ExtensionMode::Print,
                ui: None,
            },
            on_extension_error: Some(&report),
        })
        .await
        .map_err(|error| error.to_string())?
    };
    settings.lock().set_project_trusted(trusted);
    let warnings = std::mem::take(&mut *warnings.lock());
    Ok(CommandSettings { settings, warnings })
}
