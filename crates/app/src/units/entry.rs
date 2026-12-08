use std::collections::HashMap;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use pixy_core::{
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
use crate::assets;

pub(super) struct Snapshot {
    pub(super) cwd: PathBuf,
    pub(super) env: HashMap<String, String>,
    pub(super) executable_path: std::io::Result<PathBuf>,
}

#[allow(clippy::disallowed_methods, reason = "Capture the startup environment")]
fn process_environment() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

#[allow(clippy::disallowed_methods, reason = "Capture the startup cwd")]
pub(super) fn snapshot() -> std::io::Result<Option<Snapshot>> {
    let Some(cwd) = startup_cwd(std::env::current_dir())? else {
        return Ok(None);
    };
    Ok(Some(Snapshot {
        cwd,
        env: process_environment(),
        executable_path: std::env::current_exe(),
    }))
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

fn fail(message: &str) -> ExitCode {
    eprintln!("Error: {message}");
    ExitCode::FAILURE
}

pub(super) fn dispatch_tool(argv: &[OsString]) -> Option<ExitCode> {
    use pixy_core::cli::tool_command::{CALL_ENV, SOCKET_ENV, ToolCommand};
    let (command, args) = ToolCommand::from_argv(argv)?;
    let env = process_environment();
    Some(ExitCode::from(command.run(
        args,
        env.get(SOCKET_ENV).map(std::path::Path::new),
        env.get(CALL_ENV).map(String::as_str),
    )))
}

pub fn dispatch(argv: &[OsString]) -> ExitCode {
    let args: Vec<String> = argv
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let Snapshot {
        cwd,
        mut env,
        executable_path,
    } = match snapshot() {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return fail(DELETED_CWD_MESSAGE),
        Err(error) => return fail(&error.to_string()),
    };
    env.remove("OSC7577_TOKEN");
    let Some(home) = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
    else {
        return fail("HOME is not set");
    };
    let color = stderr_color(&env);
    let detached_children = Arc::new(DetachedChildTracker::default());
    let snapshot: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let environment = SessionEnvironment::new(cwd, home, move |name| env.get(name).cloned())
        .with_executable_path(executable_path)
        .with_env_snapshot(snapshot)
        .with_tty(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        );
    let (package_dir, app_config) = match assets::load(&environment) {
        Ok(assets) => assets,
        Err(message) => return fail(&message),
    };
    let environment = environment.with_app_config(app_config);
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
    let EntryOutcome::Exit(code) = outcome;
    ExitCode::from((code & 0xff) as u8)
}
