mod original;
mod units;

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    original::report_fallbacks();
    let argv: Vec<OsString> = std::env::args_os().collect();
    if let Some(code) = units::dispatch(&argv) {
        return code;
    }
    original::run(&argv[1..])
}
