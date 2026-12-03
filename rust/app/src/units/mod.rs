mod entry;
mod process;

use std::ffi::OsString;
use std::process::ExitCode;

pub fn dispatch(argv: &[OsString]) -> Option<ExitCode> {
    entry::dispatch(argv)
}
