mod entry;
mod process;
mod serve;

use std::ffi::OsString;
use std::process::ExitCode;

pub fn dispatch(argv: &[OsString]) -> ExitCode {
    if let Some(exit) = entry::dispatch_tool(argv) {
        return exit;
    }
    serve::dispatch(argv).unwrap_or_else(|| entry::dispatch(argv))
}
