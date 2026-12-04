use std::path::PathBuf;

use super::{
    extensions::{
        DialogOptions, ExtensionRunner, ExtensionUIContext, ProjectTrustContext,
        ProjectTrustDecision, ProjectTrustEvent, UiRequest, UiResponse, emit_project_trust_event,
    },
    session_environment::SessionEnvironment,
    settings_defaults,
    trust_manager::{
        ProjectTrustOption, ProjectTrustStore, TrustStoreError, get_project_trust_options,
        has_trust_requiring_project_resources,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppMode {
    Interactive,
    Print,
    Json,
    Rpc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefaultProjectTrust {
    Always,
    Never,
    Ask,
}

impl DefaultProjectTrust {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            "ask" => Some(Self::Ask),
            _ => None,
        }
    }
}

pub struct ResolveProjectTrustedOptions<'a> {
    pub environment: &'a SessionEnvironment,
    pub cwd: PathBuf,
    pub trust_store: &'a ProjectTrustStore,
    pub trust_override: Option<bool>,
    pub default_project_trust: Option<DefaultProjectTrust>,
    pub runner: Option<&'a ExtensionRunner>,
    pub project_trust_context: ProjectTrustContext,
    pub on_extension_error: Option<&'a (dyn Fn(String) + Send + Sync)>,
}

fn format_project_trust_prompt(environment: &SessionEnvironment, cwd: &std::path::Path) -> String {
    format!(
        "Trust project folder?\n{}\n\nThis allows {} to load {} settings and resources, install missing project packages, and execute project extensions.",
        cwd.display(),
        environment.app_config().app_name(),
        environment.app_config().config_dir_name()
    )
}

async fn prompt_project_trust_index(
    ui: &dyn ExtensionUIContext,
    title: String,
    labels: Vec<String>,
) -> Option<usize> {
    let response = ui
        .prompt(UiRequest::Select {
            title,
            options: labels.clone(),
            dialog: DialogOptions::default(),
        })
        .await
        .ok()?;
    let UiResponse::Text(selected) = response else {
        return None;
    };
    labels.iter().position(|label| *label == selected)
}

async fn select_project_trust_option(
    environment: &SessionEnvironment,
    cwd: &std::path::Path,
    context: &ProjectTrustContext,
) -> Option<ProjectTrustOption> {
    let options = get_project_trust_options(environment, cwd, true);
    let ui = context.ui.as_deref()?;
    let index = prompt_project_trust_index(
        ui,
        format_project_trust_prompt(environment, cwd),
        options.iter().map(|option| option.label.clone()).collect(),
    )
    .await?;
    options.into_iter().nth(index)
}

pub async fn resolve_project_trusted(
    options: ResolveProjectTrustedOptions<'_>,
) -> Result<bool, TrustStoreError> {
    if let Some(trusted) = options.trust_override {
        return Ok(trusted);
    }
    if !has_trust_requiring_project_resources(options.environment, &options.cwd) {
        return Ok(options.trust_store.get(&options.cwd)?.unwrap_or(true));
    }

    if let Some(runner) = options.runner {
        let (result, errors) = emit_project_trust_event(
            runner,
            ProjectTrustEvent {
                cwd: options.cwd.clone(),
            },
            &options.project_trust_context,
        )
        .await;
        for error in errors {
            if let Some(report) = options.on_extension_error {
                report(format!(
                    "Extension \"{}\" project_trust error: {}",
                    error.extension_path.display(),
                    error.error
                ));
            }
        }
        if let Some(result) = result {
            let trusted = result.trusted == ProjectTrustDecision::Yes;
            if result.remember == Some(true) {
                options.trust_store.set(&options.cwd, Some(trusted))?;
            }
            return Ok(trusted);
        }
    }

    if let Some(decision) = options.trust_store.get(&options.cwd)? {
        return Ok(decision);
    }

    let default = options.default_project_trust.unwrap_or_else(|| {
        DefaultProjectTrust::parse(settings_defaults::DEFAULT_PROJECT_TRUST)
            .unwrap_or(DefaultProjectTrust::Ask)
    });
    match default {
        DefaultProjectTrust::Always => return Ok(true),
        DefaultProjectTrust::Never => return Ok(false),
        DefaultProjectTrust::Ask => {}
    }

    if !options.project_trust_context.has_ui() {
        return Ok(false);
    }

    let selected = select_project_trust_option(
        options.environment,
        &options.cwd,
        &options.project_trust_context,
    )
    .await;
    match selected {
        Some(selected) => {
            if !selected.updates.is_empty() {
                options.trust_store.set_many(&selected.updates)?;
            }
            Ok(selected.trusted)
        }
        None => Ok(false),
    }
}
