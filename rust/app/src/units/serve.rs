use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use pixy_core::{config::AppConfig, core::session_environment::SessionEnvironment};
use pixy_serve::{Host, HostConfig, endpoint};

use super::entry::{Snapshot, snapshot};
use crate::original::root;

pub fn dispatch(argv: &[OsString]) -> Option<ExitCode> {
    if argv.get(1)?.to_str()? != "serve" {
        return None;
    }
    let trace_timing = argv.len() == 3 && argv[2].to_str() == Some("--trace-timing");
    if argv.len() > 2 && !trace_timing {
        eprintln!("Usage: pixy serve");
        return Some(ExitCode::from(2));
    }
    Some(match run(trace_timing) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("pixy serve: {message}");
            ExitCode::FAILURE
        }
    })
}

fn run(trace_timing: bool) -> Result<(), String> {
    let Snapshot { cwd, env } = snapshot()
        .ok()
        .flatten()
        .ok_or("The process environment is not readable")?;
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or("The home directory is not known")?;
    let package_dir = root()
        .ok_or("The package directory was not found")?
        .join("packages")
        .join("coding-agent");
    let package_json = std::fs::read_to_string(package_dir.join("package.json"))
        .map_err(|error| error.to_string())?;
    let app_config =
        AppConfig::from_package_json(&package_json).map_err(|error| error.to_string())?;
    let vars: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let environment = SessionEnvironment::new(cwd, home, move |name| env.get(name).cloned())
        .with_env_snapshot(vars)
        .with_app_config(app_config);
    let address = endpoint(&environment).map_err(|error| error.to_string())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let mut config = HostConfig::new(environment, package_dir);
    config.trace_timing = trace_timing;
    let host = Host::new(config);
    eprintln!("pixy serve: listening on {}", address.display());
    runtime
        .block_on(pixy_serve::run(host, shutdown_signal()))
        .map_err(|error| error.to_string())
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut terminate) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
