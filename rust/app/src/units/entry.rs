use std::collections::HashMap;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use pixy_core::{
    config::AppConfig,
    core::{
        output_guard::{OutputGuard, StdioOutputSink},
        session_environment::SessionEnvironment,
    },
    main::{
        DELETED_CWD_MESSAGE,
        entry::{EntryIo, EntryOutcome, EntryRequest, run_entry},
        startup_cwd,
    },
    utils::shell::DetachedChildTracker,
};

use super::process::RealProcess;
use crate::original::root;

const KILL_SWITCH: &str = "RUST_ANYTHING_UNIT_PIXY_CODING_AGENT";

pub(super) struct Snapshot {
    pub(super) cwd: PathBuf,
    pub(super) env: HashMap<String, String>,
}

#[allow(clippy::disallowed_methods)]
pub(super) fn snapshot() -> std::io::Result<Option<Snapshot>> {
    let Some(cwd) = startup_cwd(std::env::current_dir())? else {
        return Ok(None);
    };
    let env = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    Ok(Some(Snapshot { cwd, env }))
}

fn stderr_color(env: &HashMap<String, String>) -> bool {
    std::io::stderr().is_terminal()
        && !env.contains_key("NO_COLOR")
        && env.get("TERM").is_none_or(|term| term != "dumb")
}

async fn read_stdin() -> Option<String> {
    if std::io::stdin().is_terminal() {
        return None;
    }
    tokio::task::spawn_blocking(|| {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::io::stdin().lock().read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .ok()
    .flatten()
}

async fn read_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).ok()?;
        Some(line.trim_end_matches(['\r', '\n']).to_owned())
    })
    .await
    .ok()
    .flatten()
}

fn fail(message: &str) -> Option<ExitCode> {
    eprintln!("Error: {message}");
    Some(ExitCode::from(1))
}

/// `None` hands the call to the original: the kill switch, or a case other units still own.
pub fn dispatch(argv: &[OsString]) -> Option<ExitCode> {
    let args: Vec<String> = argv
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let Snapshot { cwd, mut env } = match snapshot() {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return fail(DELETED_CWD_MESSAGE),
        Err(error) => return fail(&error.to_string()),
    };
    env.remove("OSC7577_TOKEN");
    if env
        .get(KILL_SWITCH)
        .is_some_and(|value| value == "original")
    {
        return None;
    }
    let Some(home) = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
    else {
        return fail("HOME is not set");
    };
    let Some(root) = root() else {
        return fail(
            "cannot find the package files; set RUST_ANYTHING_REPO to the absolute path of the folder that holds `packages/`",
        );
    };
    let package_dir = root.join("packages").join("coding-agent");
    let app_config = match std::fs::read_to_string(package_dir.join("package.json"))
        .map_err(|error| error.to_string())
        .and_then(|text| AppConfig::from_package_json(&text).map_err(|error| error.to_string()))
    {
        Ok(config) => config,
        Err(message) => return fail(&format!("cannot read package.json: {message}")),
    };
    let color = stderr_color(&env);
    let detached_children = Arc::new(DetachedChildTracker::default());
    let snapshot: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let environment = SessionEnvironment::new(cwd, home, move |name| env.get(name).cloned())
        .with_env_snapshot(snapshot)
        .with_app_config(app_config)
        .with_tty(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        );
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return fail("cannot start the async runtime");
    };
    let outcome = runtime.block_on(run_entry(
        EntryRequest {
            argv: args,
            environment: environment.clone(),
            package_dir,
        },
        EntryIo {
            output: OutputGuard::new(Arc::new(StdioOutputSink::new(color))),
            process: Arc::new(RealProcess {
                detached_children: detached_children.clone(),
                environment,
            }),
            detached_children,
            stdin: Box::new(|| Box::pin(read_stdin())),
            read_line: Box::new(|| Box::pin(read_line())),
            rpc_input: Box::new(|| Box::new(tokio::io::stdin())),
        },
    ));
    match outcome {
        EntryOutcome::Exit(code) => Some(ExitCode::from((code & 0xff) as u8)),
        EntryOutcome::Original => None,
    }
}
