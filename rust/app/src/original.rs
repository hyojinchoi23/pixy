use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

const PROGRAM: &str = "node";
const BUNDLE: &str = "packages/coding-agent/dist/bundle/cli.js";
const PACKAGE_MANIFEST: &str = "packages/coding-agent/package.json";
const ROOT_ENV: &str = "RUST_ANYTHING_REPO";
const FALLBACK_LOG: &str = "RUST_ANYTHING_FALLBACK_LOG";

fn is_original_root(path: &Path) -> bool {
    path.is_absolute() && path.join(PACKAGE_MANIFEST).is_file()
}

/// The folder holding the original `packages/`: the absolute path in `RUST_ANYTHING_REPO`, else the
/// nearest folder above this executable that has it. Nothing from the build machine is used.
#[allow(clippy::disallowed_methods)]
pub fn root() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os(ROOT_ENV).map(PathBuf::from)
        && is_original_root(&configured)
    {
        return Some(configured);
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.ancestors()
        .skip(1)
        .find(|dir| is_original_root(dir))
        .map(Path::to_path_buf)
}

fn bundle_path() -> Option<PathBuf> {
    let path = root()?.join(BUNDLE);
    path.is_file().then_some(path)
}

#[allow(clippy::disallowed_methods)]
fn log() -> Option<std::fs::File> {
    let path = std::env::var_os(FALLBACK_LOG)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

/// Tells `rust-anything app replay` this build counts its fallbacks, even when it makes none.
pub fn report_fallbacks() {
    let _ = log();
}

/// Runs the original with the same arguments, stdin and environment, and passes its output and
/// exit code through. Each call is one fallback.
pub fn run(args: &[OsString]) -> ExitCode {
    run_with(args, None)
}

/// For glue that read stdin and then declines the case: runs the original with `input` as its
/// stdin. Each call is one fallback.
#[allow(dead_code)]
pub fn run_with_stdin(args: &[OsString], input: &[u8]) -> ExitCode {
    run_with(args, Some(input))
}

fn run_with(args: &[OsString], input: Option<&[u8]>) -> ExitCode {
    if let Some(mut file) = log() {
        let _ = writeln!(file, "fallback");
    }
    let Some(bundle) = bundle_path() else {
        eprintln!(
            "front door: cannot find the original `{BUNDLE}`; set {ROOT_ENV} to the absolute path of the folder that holds `packages/`"
        );
        return ExitCode::from(127);
    };
    let mut command = Command::new(PROGRAM);
    command.arg(bundle).args(args);
    #[cfg(unix)]
    if input.is_none() {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        eprintln!("front door: cannot run the original `{PROGRAM} {BUNDLE}`: {error}");
        return ExitCode::from(127);
    }
    let status = match input {
        None => command.status(),
        Some(input) => command
            .stdin(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                if let Some(mut pipe) = child.stdin.take() {
                    let _ = pipe.write_all(input);
                }
                child.wait()
            }),
    };
    match status {
        Ok(status) => ExitCode::from(exit_code(status)),
        Err(e) => {
            eprintln!("front door: cannot run the original `{PROGRAM} {BUNDLE}`: {e}");
            ExitCode::from(127)
        }
    }
}

fn exit_code(status: ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return (code & 0xff) as u8;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return (128 + signal) as u8;
        }
    }
    1
}
