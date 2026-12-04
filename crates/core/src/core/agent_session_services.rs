use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::{config::get_agent_dir, utils::paths::PathInputOptions};

use super::{
    extensions::{ExtensionRunner, FlagType, FlagValue},
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions},
    resource_loader::{
        DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoaderError,
        ResourceLoaderReloadOptions,
    },
    resource_support::resolve_path,
    session_environment::SessionEnvironment,
    settings_manager::{SettingsManager, SettingsManagerCreateOptions},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeDiagnosticKind {
    Info,
    Warning,
    Error,
    ExtensionLoadFailure,
}

impl RuntimeDiagnosticKind {
    pub fn is_error(self) -> bool {
        matches!(self, Self::Error | Self::ExtensionLoadFailure)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentSessionRuntimeDiagnostic {
    pub kind: RuntimeDiagnosticKind,
    pub message: String,
}

#[derive(Default)]
pub struct CreateAgentSessionServicesOptions {
    pub cwd: PathBuf,
    pub agent_dir: Option<PathBuf>,
    pub settings_manager: Option<Arc<Mutex<SettingsManager>>>,
    pub model_runtime: Option<ModelRuntime>,
    pub model_runtime_signal: Option<CancellationToken>,
    pub extension_flag_values: IndexMap<String, FlagValue>,
    pub resource_loader_options: DefaultResourceLoaderOptions,
    pub resource_loader_reload_options: ResourceLoaderReloadOptions,
}

pub struct AgentSessionServices {
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub model_runtime: ModelRuntime,
    pub settings_manager: Arc<Mutex<SettingsManager>>,
    pub resource_loader: DefaultResourceLoader,
    pub diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServicesError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    ResourceLoader(#[from] ResourceLoaderError),
    #[error("{0}")]
    ModelRuntime(String),
}

fn diagnostic(kind: RuntimeDiagnosticKind, message: String) -> AgentSessionRuntimeDiagnostic {
    AgentSessionRuntimeDiagnostic { kind, message }
}

fn apply_extension_flag_values(
    runner: &ExtensionRunner,
    flag_values: &IndexMap<String, FlagValue>,
) -> Vec<AgentSessionRuntimeDiagnostic> {
    if flag_values.is_empty() {
        return Vec::new();
    }
    let mut diagnostics = Vec::new();
    let registered = runner.get_flags();
    let mut unknown = Vec::new();
    for (name, value) in flag_values {
        let Some(flag) = registered.get(name) else {
            unknown.push(name.clone());
            continue;
        };
        match (flag.kind, value) {
            (FlagType::Boolean, _) => runner.set_flag_value(name.clone(), FlagValue::Boolean(true)),
            (FlagType::String, FlagValue::String(text)) => {
                runner.set_flag_value(name.clone(), FlagValue::String(text.clone()));
            }
            (FlagType::String, FlagValue::Boolean(_)) => diagnostics.push(diagnostic(
                RuntimeDiagnosticKind::Error,
                format!("Extension flag \"--{name}\" requires a value"),
            )),
        }
    }
    if !unknown.is_empty() {
        diagnostics.push(diagnostic(
            RuntimeDiagnosticKind::Error,
            format!(
                "Unknown option{}: {}",
                if unknown.len() == 1 { "" } else { "s" },
                unknown
                    .iter()
                    .map(|name| format!("--{name}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    diagnostics
}

pub async fn create_agent_session_services(
    environment: &SessionEnvironment,
    options: CreateAgentSessionServicesOptions,
) -> Result<AgentSessionServices, ServicesError> {
    let cwd = resolve_path(
        environment,
        &options.cwd.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let agent_dir = match &options.agent_dir {
        Some(dir) => resolve_path(
            environment,
            &dir.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        ),
        None => get_agent_dir(environment)?,
    };
    let settings = match options.settings_manager {
        Some(settings) => settings,
        None => Arc::new(Mutex::new(SettingsManager::create(
            environment,
            Some(Path::new(&agent_dir)),
            SettingsManagerCreateOptions::default(),
        )?)),
    };
    let environment = &super::sdk::environment_with_http(environment, &settings.lock())?;
    let mut model_runtime = match options.model_runtime {
        Some(runtime) => runtime,
        None => ModelRuntime::create(
            environment,
            CreateModelRuntimeOptions {
                auth_path: Some(agent_dir.join("auth.json")),
                models_path: ModelsPath::File(agent_dir.join("models.json")),
                signal: options.model_runtime_signal,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| ServicesError::ModelRuntime(error.to_string()))?,
    };
    model_runtime.set_http_settings_source(super::sdk::http_settings_source(settings.clone()));
    let mut resource_loader = DefaultResourceLoader::new(
        environment,
        &cwd,
        &agent_dir,
        settings.clone(),
        options.resource_loader_options,
    );
    resource_loader
        .reload(options.resource_loader_reload_options)
        .await?;

    let mut diagnostics = Vec::new();
    model_runtime
        .refresh(ModelsRefreshOptions {
            allow_network: false,
            ..Default::default()
        })
        .await
        .map_err(|error| ServicesError::ModelRuntime(error.to_string()))?;
    if let Some(error) = model_runtime.get_error() {
        diagnostics.push(diagnostic(
            RuntimeDiagnosticKind::Warning,
            format!("models.json error: {error}"),
        ));
    }
    diagnostics.extend(apply_extension_flag_values(
        &super::resource_loader::ResourceLoader::get_extensions(&resource_loader).runner,
        &options.extension_flag_values,
    ));

    Ok(AgentSessionServices {
        cwd,
        agent_dir,
        model_runtime,
        settings_manager: settings,
        resource_loader,
        diagnostics,
    })
}
