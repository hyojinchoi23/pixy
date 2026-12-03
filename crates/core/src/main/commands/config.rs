use std::path::Path;

use crate::{
    core::session_environment::SessionEnvironment,
    main::{
        commands::{
            report_settings_errors,
            trust::{CommandSettingsOptions, create_command_settings},
        },
        console::{Console, Style},
    },
};

/// `pixy config`: validates its arguments like the original, then reports that the resource
/// selector screen is not available (ADR-053 leaves screens to the later common interface).
pub async fn handle_config_command(
    args: &[String],
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Option<i32> {
    let (command, rest) = args.split_first()?;
    if command != "config" {
        return None;
    }
    let app = environment.app_config().app_name().to_owned();
    let config_dir = environment.app_config().config_dir_name().to_owned();
    let usage = format!("{app} config [-l] [--approve|--no-approve]");
    if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
        console.log(&format!(
            "{}
  {usage}

Open the resource configuration TUI to enable or disable package resources.
Without -l, starts in global settings (~/{config_dir}/agent/settings.json).
Press Tab in the TUI to switch between global and project-local modes.

Options:
  -l, --local       Edit project overrides ({config_dir}/settings.json)
  -a, --approve     Trust project-local files for this command with -l
  -na, --no-approve Ignore project-local files for this command with -l
",
            console.out(Style::Bold, "Usage:")
        ));
        return Some(0);
    }
    let mut local = false;
    let mut trust_override = None;
    for arg in rest {
        match arg.as_str() {
            "-l" | "--local" => local = true,
            "-a" | "--approve" => trust_override = Some(true),
            "-na" | "--no-approve" => trust_override = Some(false),
            _ if arg.starts_with('-') => {
                console.error_line(Style::Red, &format!("Unknown option {arg} for \"config\"."));
                console.error_line(Style::Dim, &format!("Use \"{app} --help\" or \"{usage}\"."));
                return Some(1);
            }
            _ => {
                console.error_line(Style::Red, &format!("Unexpected argument {arg}."));
                console.error_line(Style::Dim, &format!("Usage: {usage}"));
                return Some(1);
            }
        }
    }
    let settings = match create_command_settings(CommandSettingsOptions {
        environment,
        cwd: environment.cwd(),
        agent_dir,
        trust_override,
        saved_trust_only: false,
    })
    .await
    {
        Ok(settings) => settings,
        Err(message) => {
            console.error_line(Style::Red, &format!("Error: {message}"));
            return Some(1);
        }
    };
    for warning in &settings.warnings {
        console.error_line(Style::Yellow, &format!("Warning: {warning}"));
    }
    if local && !settings.settings.lock().is_project_trusted() {
        console.error_line(
            Style::Red,
            "Project is not trusted. Use --approve to modify local resource config.",
        );
        return Some(1);
    }
    report_settings_errors(console, &settings.settings, "config command");
    console.error_line(
        Style::Red,
        &format!(
            "Error: {app} config needs the interactive screen, which {app} does not support yet. Edit the resource lists in settings.json instead."
        ),
    );
    Some(1)
}
