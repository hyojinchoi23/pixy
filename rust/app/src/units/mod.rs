mod entry;
mod process;
mod serve;

use std::ffi::OsString;
use std::process::ExitCode;

pub fn dispatch(argv: &[OsString]) -> Option<ExitCode> {
    serve::dispatch(argv).or_else(|| entry::dispatch(argv))
}
