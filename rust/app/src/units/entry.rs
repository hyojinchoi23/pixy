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
    main::entry::{EntryIo, EntryOutcome, EntryRequest, run_entry},
    utils::shell::DetachedChildTracker,
};
use tokio::io::AsyncReadExt;

use super::process::RealProcess;
use crate::original::root;

const KILL_SWITCH: &str = "RUST_ANYTHING_UNIT_PIXY_CODING_AGENT";

struct Snapshot {
    cwd: PathBuf,
    env: HashMap<String, String>,
}

#[allow(clippy::disallowed_methods)]
fn snapshot() -> Option<Snapshot> {
    let cwd = std::env::current_dir().ok()?;
    let env = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    Some(Snapshot { cwd, env })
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
    let mut bytes = Vec::new();
    tokio::io::stdin().read_to_end(&mut bytes).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn dispatch(argv: &[OsString]) -> Option<ExitCode> {
    let args: Vec<String> = argv
        .iter()
        .skip(1)
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    let Snapshot { cwd, env } = snapshot()?;
    if env
        .get(KILL_SWITCH)
        .is_some_and(|value| value == "original")
    {
        return None;
    }
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)?;
    let package_dir = root()?.join("packages").join("coding-agent");
    let package_json = std::fs::read_to_string(package_dir.join("package.json")).ok()?;
    let app_config = AppConfig::from_package_json(&package_json).ok()?;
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
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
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
            rpc_input: Box::new(|| Box::new(tokio::io::stdin())),
        },
    ));
    match outcome {
        EntryOutcome::Exit(code) => Some(ExitCode::from((code & 0xff) as u8)),
        EntryOutcome::Original => None,
    }
}
